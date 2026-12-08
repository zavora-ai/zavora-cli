//! What folder trust fingerprints: every project configuration file a run
//! loads, in the working directory, the project root and every directory
//! between them, whatever wrote it.
//!
//! | Where | Files |
//! |---|---|
//! | Each directory from the project root down to the working directory | [`LEVEL_FILES`], and every file below [`LEVEL_DIRS`] |
//! | Each of those directories' plugins | Manifests, hooks files, MCP files, entry points, skill, agent and command directories, wherever `.zavora/plugins.toml` puts them |
//! | Below the working directory, four directories deep | [`INSTRUCTION_NAMES`], which the harness reads where the model works |
//! | Anywhere in the project | Files an instruction file imports |
//!
//! Zavora's own state in `.zavora/` (sessions, memory, telemetry, todos, file
//! history, the search index) is not configuration and is not fingerprinted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Configuration files, relative to each directory a run loads from.
pub const LEVEL_FILES: &[&str] = &[
    ".zavora/config.toml",
    ".zavora/agents.toml",
    ".zavora/agent-selection.toml",
    ".zavora/skills.toml",
    ".zavora/plugins.toml",
    ".zavora/capabilities.toml",
    ".zavora/lsp.json",
    ".mcp.json",
    ".adk/harness.toml",
    ".adk/vision.toml",
    ".adk/AGENTS.md",
    ".kiro/settings/lsp.json",
    ".gemini/settings.json",
    ".gemini/GEMINI.md",
    ".claude/CLAUDE.md",
    "AGENTS.md",
    "AGENTS.override.md",
    "AGENT.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
    "GEMINI.md",
    "MEMORY.md",
];

/// Configuration directories, relative to each directory a run loads from:
/// every file below them counts, since a skill or plugin runs its scripts.
pub const LEVEL_DIRS: &[&str] = &[
    ".agents",
    ".skills",
    ".adk/skills",
    ".claude/agents",
    ".claude/skills",
    ".claude/plugins",
    ".claude/rules",
    ".claude-plugin",
    ".codex-plugin",
    ".gemini/agents",
    ".gemini/skills",
    ".gemini/extensions",
    ".opencode/agents",
    ".opencode/skills",
    ".grok/agents",
    ".grok/skills",
    ".grok/plugins",
    ".zavora/agents",
    ".zavora/skills",
    ".zavora/teams",
    ".zavora/plugins",
];

/// Instruction files the harness reads from directories below the working
/// directory as the model works in them: its project file and fallbacks.
pub const INSTRUCTION_NAMES: &[&str] = &["AGENTS.md", "AGENT.md", "CLAUDE.md"];

/// How deep below the working directory instruction files are looked for,
/// and which directories are not searched: the harness's own bounds.
const NESTED_DEPTH: usize = 4;
const NESTED_SKIP: &[&str] = &["target", "node_modules", ".git"];

/// How deep a configuration directory is walked; links are followed, so this
/// also ends a loop of links.
const WALK_DEPTH: usize = 16;

/// The most files a manifest lists. Past it the manifest carries
/// [`OVER_LIMIT`], which never matches a record, so such a folder is trusted
/// for one run at a time only.
pub const FILE_LIMIT: usize = 10_000;

/// The entry standing for the files past [`FILE_LIMIT`].
pub const OVER_LIMIT: &str = "(more configuration files than folder trust fingerprints)";

/// One fingerprinted file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedFile {
    pub digest: String,
    /// The directory, relative to the project root (`""` for the root), whose
    /// configuration this file is; none for a file another file names (an
    /// import, a plugin elsewhere), which is compared but never missed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
}

/// Every configuration file a run in one directory loads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    /// By path relative to the project root, `/`-separated; absolute outside it.
    pub files: BTreeMap<String, RecordedFile>,
    /// The directories from the project root down to the working directory,
    /// relative to the root.
    pub levels: Vec<String>,
}

/// `path` as a manifest key: relative to `root` and `/`-separated inside it,
/// as displayed outside it.
pub fn key(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(inside) => inside
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => path.display().to_string(),
    }
}

/// The SHA-256 of a regular file's bytes; `None` for anything else.
fn file_digest(path: &Path) -> Option<String> {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(format!("sha256:{:x}", Sha256::digest(&bytes)))
}

impl Manifest {
    /// Adds `path` unless it is listed already or not a regular file.
    fn add(&mut self, root: &Path, path: &Path, level: Option<&str>) {
        if self.files.len() >= FILE_LIMIT {
            self.files.insert(
                OVER_LIMIT.to_string(),
                RecordedFile {
                    digest: OVER_LIMIT.to_string(),
                    level: None,
                },
            );
            return;
        }
        let key = key(root, path);
        if self.files.contains_key(&key) {
            return;
        }
        if let Some(digest) = file_digest(path) {
            self.files.insert(
                key,
                RecordedFile {
                    digest,
                    level: level.map(str::to_string),
                },
            );
        }
    }

    /// Adds every regular file below `dir`, following links.
    fn walk(&mut self, root: &Path, dir: &Path, level: Option<&str>, depth: usize) {
        if depth > WALK_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths = entries
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => self.walk(root, &path, level, depth + 1),
                Ok(meta) if meta.is_file() => self.add(root, &path, level),
                _ => {}
            }
        }
    }

    /// Adds `path`, a file or a directory.
    fn add_any(&mut self, root: &Path, path: &Path, level: Option<&str>) {
        if path.is_dir() {
            self.walk(root, path, level, 0);
        } else {
            self.add(root, path, level);
        }
    }

    /// Adds the instruction files below `cwd`, as the harness finds them.
    fn nested(&mut self, root: &Path, cwd: &Path) {
        let mut directories = vec![(cwd.to_path_buf(), 0)];
        while let Some((directory, depth)) = directories.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name();
                if kind.is_dir()
                    && !kind.is_symlink()
                    && depth < NESTED_DEPTH
                    && !NESTED_SKIP.iter().any(|skip| name == *skip)
                {
                    directories.push((entry.path(), depth + 1));
                } else if depth > 0 && INSTRUCTION_NAMES.iter().any(|known| name == *known) {
                    let level = key(root, &directory);
                    self.add(root, &entry.path(), Some(&level));
                }
            }
        }
    }
}

/// The directories from `root` down to `cwd`, root first.
fn chain(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut chain = cwd
        .ancestors()
        .take_while(|directory| directory.starts_with(root))
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    chain.reverse();
    if chain.is_empty() {
        chain.push(root.to_path_buf());
    }
    chain
}

/// Every configuration file a run in `cwd` loads, for the project rooted at
/// `root` (both canonical); `home` resolves instruction imports.
pub fn build(root: &Path, cwd: &Path, home: Option<&Path>) -> Manifest {
    let mut manifest = Manifest::default();
    for directory in chain(root, cwd) {
        let level = key(root, &directory);
        for relative in LEVEL_FILES {
            manifest.add(root, &directory.join(relative), Some(&level));
        }
        for relative in LEVEL_DIRS {
            manifest.walk(root, &directory.join(relative), Some(&level), 0);
        }
        for plugin in crate::plugins::project_plugins(&directory) {
            let canonical =
                |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            let inside = |path: &Path| canonical(path).starts_with(&directory);
            let components = &plugin.components;
            let files = plugin
                .manifest
                .iter()
                .chain(&components.hook_files)
                .chain(&components.mcp_files)
                .chain(&components.app_files)
                .chain(&components.executable_entrypoints)
                .chain(&components.skill_roots)
                .chain(&components.agent_roots)
                .chain(&components.command_roots);
            for path in files {
                let level = inside(path).then_some(level.as_str());
                manifest.add_any(root, &canonical(path), level);
            }
        }
        manifest.levels.push(level);
    }
    manifest.nested(root, cwd);
    if let Ok(resolved) = crate::skills::resolve_instructions_scoped(cwd, home, true) {
        for path in resolved.sources.iter().chain(&resolved.deferred_sources) {
            if path.starts_with(root) {
                manifest.add(root, path, None);
            }
        }
    }
    manifest
}

/// What differs between a recorded file list and a manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TrustChanges {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    /// The record predates file fingerprints, so every file counts as added.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unrecorded: bool,
}

impl TrustChanges {
    /// The changes from `recorded` to `manifest`. A recorded file is missed
    /// only when its directory is one this run loads from.
    pub fn between(recorded: &BTreeMap<String, RecordedFile>, manifest: &Manifest) -> Self {
        let mut changes = Self::default();
        for (key, file) in &manifest.files {
            match recorded.get(key) {
                None => changes.added.push(key.clone()),
                Some(previous) if previous.digest != file.digest || key == OVER_LIMIT => {
                    changes.changed.push(key.clone());
                }
                Some(_) => {}
            }
        }
        for (key, file) in recorded {
            if file
                .level
                .as_ref()
                .is_some_and(|level| manifest.levels.contains(level))
                && !manifest.files.contains_key(key)
            {
                changes.removed.push(key.clone());
            }
        }
        changes
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }

    /// `2 added, 1 changed`, naming only what is present.
    pub fn counts(&self) -> String {
        [
            (self.added.len(), "added"),
            (self.changed.len(), "changed"),
            (self.removed.len(), "removed"),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect::<Vec<_>>()
        .join(", ")
    }

    /// One line per file: `added pkg/.zavora/config.toml`.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (what, paths) in [
            ("added", &self.added),
            ("changed", &self.changed),
            ("removed", &self.removed),
        ] {
            lines.extend(paths.iter().map(|path| format!("{what} {path}")));
        }
        lines
    }
}

/// The record's files after a person trusts `manifest`: the directories this
/// run loads from take the manifest's files; the others keep what was trusted
/// for them before.
pub fn merged(
    previous: Option<&BTreeMap<String, RecordedFile>>,
    manifest: &Manifest,
) -> BTreeMap<String, RecordedFile> {
    let mut files = previous
        .into_iter()
        .flatten()
        .filter(|(_, file)| match &file.level {
            Some(level) => !manifest.levels.contains(level),
            None => true,
        })
        .map(|(key, file)| (key.clone(), file.clone()))
        .collect::<BTreeMap<_, _>>();
    files.extend(
        manifest
            .files
            .iter()
            .filter(|(key, _)| key.as_str() != OVER_LIMIT)
            .map(|(key, file)| (key.clone(), file.clone())),
    );
    files
}
