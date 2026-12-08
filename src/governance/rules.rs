//! Profile `permission_rules` as an ADK-Rust policy layer.
//!
//! `always_deny` and `always_ask` patterns (and `require_confirm_tool`, which
//! is an ask) are translated once into a `DeclarativePolicy` and evaluated by
//! `authorize_tool_call` on every call, before any approval is consulted.
//! `always_allow` and `approve_tool` are approvals, not policy: standing rules
//! and the prompter's flags answer them (`crate::governed`).
//!
//! `DeclarativePolicy` decides by the first matching rule, so the order of the
//! emitted rules is what makes deny win: every deny rule, then every ask rule,
//! then allow for everything else.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use adk_rust::{ArgPredicate, DeclarativePolicy, PolicyDecision, PolicyRule, ToolPolicyRequest};
use serde_json::Value;

use crate::tool_policy::{PermissionRules, ToolPattern};

/// Name the policy carries, so ADK-Rust audit records cite
/// `tool_policy:zavora-permission-rules`.
pub const PERMISSION_POLICY_REF: &str = "zavora-permission-rules";

/// Where translated patterns and errors come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleList {
    AlwaysDeny,
    AlwaysAsk,
}

impl RuleList {
    fn key(self) -> &'static str {
        match self {
            RuleList::AlwaysDeny => "permission_rules.always_deny",
            RuleList::AlwaysAsk => "permission_rules.always_ask (or require_confirm_tool)",
        }
    }
}

/// A pattern the policy grammar cannot express.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleError {
    /// The content part has a `*` before its end. Content matches exactly, or
    /// by prefix with one trailing `*`.
    UnsupportedContentGlob { list: RuleList, pattern: String },
    /// The tool has no argument a content pattern can be matched against.
    NoContentArgument { list: RuleList, pattern: String },
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuleError::UnsupportedContentGlob { list, pattern } => write!(
                f,
                "invalid permission rule '{pattern}' in {}: a content pattern may end in one '*' \
                 (a prefix, such as 'bash:git push*' or 'write_file:.github/*') or have \
                 none (an exact value); a '*' anywhere else is not supported. Replace it with a \
                 prefix or with one rule per exact value (docs/PERMISSIONS.md, \"Patterns\").",
                list.key()
            ),
            RuleError::NoContentArgument { list, pattern } => {
                let tool = split_pattern(pattern).0;
                write!(
                    f,
                    "invalid permission rule '{pattern}' in {}: '{tool}' has no argument a \
                     content pattern can match. Content patterns apply to bash (the command) \
                     and read_file, write_file and edit_file (the path), and to their 2.1 \
                     names; name the tool alone to cover all of its calls.",
                    list.key()
                )
            }
        }
    }
}

impl std::error::Error for RuleError {}

/// Zavora 2.1's file and shell tool names and the harness tools that replaced
/// them. A rule may name either; it is enforced on both until 3.0.
pub const TOOL_RENAMES: &[(&str, &str)] = &[
    (crate::tools::FS_READ_TOOL_NAME, "read_file"),
    (crate::tools::FS_WRITE_TOOL_NAME, "write_file"),
    (crate::tools::FILE_EDIT_TOOL_NAME, "edit_file"),
    (crate::tools::EXECUTE_BASH_TOOL_NAME, "bash"),
];

/// The harness tool that writes several files from one patch.
pub const APPLY_PATCH_TOOL_NAME: &str = "apply_patch";

/// The tools the worker gets from the harness.
pub const HARNESS_TOOL_NAMES: &[&str] = &[
    "read_file",
    "glob",
    "grep",
    "harness_help",
    "write_file",
    "edit_file",
    APPLY_PATCH_TOOL_NAME,
    "bash",
    "shell_output",
    "shell_kill",
    "exit_plan_mode",
];

/// Every tool name ADK-Rust 3.0's harness reserves, whether or not this build
/// enables the tool: another tool may not use one.
pub const HARNESS_RESERVED_NAMES: &[&str] = &[
    "read_file",
    "glob",
    "grep",
    "harness_help",
    "write_file",
    "edit_file",
    APPLY_PATCH_TOOL_NAME,
    "bash",
    "shell_output",
    "shell_kill",
    "write_todos",
    "update_todo",
    "exit_plan_mode",
    "list_skills",
    "load_skill",
    "load_skill_resource",
    "search_skills",
    "memory_read",
    "memory_write",
    "memory_delete",
    "memory_search",
    "memory_remember",
    "web_fetch",
    "web_search",
    "mcp_list_resources",
    "mcp_read_resource",
];

/// The argument a permission rule's content pattern matches after `tool:`: the
/// command for the shell, the path for the file tools.
pub fn policy_content(tool_name: &str, args: &serde_json::Value) -> Option<String> {
    let key = match tool_name {
        "execute_bash" | "bash" => "command",
        "fs_read" | "fs_write" | "read_file" | "write_file" | "edit_file" => "path",
        "file_edit" => "file_path",
        _ => return None,
    };
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Zavora's name for a harness tool that replaces one of its own
/// (`execute_bash` for `bash`).
pub fn legacy_tool_name(harness: &str) -> Option<&'static str> {
    TOOL_RENAMES
        .iter()
        .find(|(_, renamed)| *renamed == harness)
        .map(|(legacy, _)| *legacy)
}

/// Whether `tool` is the shell under either name.
pub fn is_shell_tool(tool: &str) -> bool {
    tool == crate::tools::EXECUTE_BASH_TOOL_NAME || tool == "bash"
}

fn writes_files(tool: &str) -> bool {
    matches!(
        tool,
        crate::tools::FS_WRITE_TOOL_NAME
            | crate::tools::FILE_EDIT_TOOL_NAME
            | "write_file"
            | "edit_file"
    )
}

/// JSON pointer of the argument a `tool:content` pattern matches.
pub fn content_pointer(tool: &str) -> Option<&'static str> {
    match tool {
        crate::tools::EXECUTE_BASH_TOOL_NAME | "bash" => Some("/command"),
        crate::tools::FS_READ_TOOL_NAME
        | crate::tools::FS_WRITE_TOOL_NAME
        | "read_file"
        | "write_file"
        | "edit_file" => Some("/path"),
        crate::tools::FILE_EDIT_TOOL_NAME => Some("/file_path"),
        _ => None,
    }
}

/// The tool names a rule's tool pattern is enforced on: the pattern itself and
/// the other name of each renamed tool it covers (`execute_bash` and `bash`).
pub fn enforced_tool_names(tool: &str) -> Vec<String> {
    let mut names = vec![tool.to_string()];
    for (legacy, renamed) in TOOL_RENAMES {
        let covers_legacy = crate::tool_policy::matches_wildcard(tool, legacy);
        let covers_renamed = crate::tool_policy::matches_wildcard(tool, renamed);
        if covers_legacy && !covers_renamed {
            names.push((*renamed).to_string());
        } else if covers_renamed && !covers_legacy {
            names.push((*legacy).to_string());
        }
    }
    names
}

/// Splits a pattern into its tool glob and optional content.
///
/// MCP tool names carry `:` themselves, so `mcp:docs:search` and `mcp:docs:*`
/// name tools; they are never read as tool `mcp` with content `docs:search`.
pub fn split_pattern(pattern: &str) -> (&str, Option<&str>) {
    if pattern.starts_with("mcp:") {
        return (pattern, None);
    }
    match pattern.split_once(':') {
        Some((tool, content)) => (tool, Some(content)),
        None => (pattern, None),
    }
}

/// What one deny or ask pattern becomes.
struct Translated {
    /// Rules matched against the call's own arguments, as written.
    rules: Vec<PolicyRule>,
    /// Rules on a path, matched against each spelling of each path the call
    /// acts on ([`path_candidates`]).
    path_rules: Vec<PolicyRule>,
    /// The decision for a patch that does not parse, for a path rule on
    /// writes: its files cannot be read, so the rule covers it.
    unreadable_patch: Option<PolicyDecision>,
}

fn translate(list: RuleList, pattern: &ToolPattern) -> Result<Translated, RuleError> {
    let raw = pattern.0.trim();
    let decision = |reason: String| match list {
        RuleList::AlwaysDeny => PolicyDecision::deny(reason),
        RuleList::AlwaysAsk => PolicyDecision::require_approval(reason),
    };
    let reason = match list {
        RuleList::AlwaysDeny => format!("denied by permission rule '{raw}'"),
        RuleList::AlwaysAsk => format!("permission rule '{raw}' asks before this call"),
    };
    let (tool, content) = split_pattern(raw);
    let names = enforced_tool_names(tool);
    let mut translated = Translated {
        rules: Vec::with_capacity(names.len() + 1),
        path_rules: Vec::new(),
        unreadable_patch: None,
    };
    for name in &names {
        let mut rule = PolicyRule::new(name.as_str(), decision(reason.clone()));
        if let Some(content) = content {
            let pointer = content_pointer(name).ok_or_else(|| RuleError::NoContentArgument {
                list,
                pattern: raw.to_string(),
            })?;
            let (value, prefix) = match content.find('*') {
                None => (content, false),
                Some(star) if star + 1 == content.len() => (&content[..star], true),
                Some(_) => {
                    return Err(RuleError::UnsupportedContentGlob {
                        list,
                        pattern: raw.to_string(),
                    });
                }
            };
            let predicate = |value: &str| {
                if prefix {
                    ArgPredicate::starts_with(pointer, value)
                } else {
                    ArgPredicate::equals(pointer, Value::String(value.to_string()))
                }
            };
            if !is_shell_tool(name) {
                for spelled in content_spellings(value, prefix) {
                    translated.path_rules.push(
                        PolicyRule::new(name.as_str(), decision(reason.clone()))
                            .when(predicate(&spelled)),
                    );
                }
            }
            rule = rule.when(predicate(value));
        }
        translated.rules.push(rule);
    }
    // A patch names its files in its body: a tool rule on writes or edits
    // covers every patch, and a path rule each file of one
    // (`PermissionPolicy::decide`).
    if names.iter().any(|name| writes_files(name))
        && !crate::tool_policy::matches_wildcard(tool, APPLY_PATCH_TOOL_NAME)
    {
        match content {
            None => translated
                .rules
                .push(PolicyRule::new(APPLY_PATCH_TOOL_NAME, decision(reason))),
            Some(_) => {
                translated.unreadable_patch = Some(decision(format!(
                    "{reason}; the patch does not parse, so the files it changes cannot be \
                     matched against the rule"
                )));
            }
        }
    }
    Ok(translated)
}

/// The spellings of a path rule's content (`value`, a prefix when `prefix`)
/// a call's paths are compared with: as written, with `.` and `..` resolved
/// lexically, an absolute one also with its symlinks followed, and each
/// case-folded. A prefix keeps its trailing `/`.
fn content_spellings(value: &str, prefix: bool) -> Vec<String> {
    use crate::governed::sandbox::{fold, normalize, resolve};
    let directory = prefix && (value.is_empty() || value.ends_with(['/', '\\']));
    let text = |path: &Path| {
        let mut text = slash_text(path);
        if directory && !text.ends_with('/') && !text.is_empty() {
            text.push('/');
        }
        text
    };
    let lexical = lexical(Path::new(value));
    let mut forms = vec![lexical.clone()];
    if lexical.is_absolute() {
        forms.push(resolve(&normalize(&lexical)));
    }
    let mut spellings = vec![value.to_string()];
    for form in forms {
        spellings.push(text(&form));
        spellings.push(text(&fold(&form)));
    }
    let mut seen = std::collections::HashSet::new();
    spellings.retain(|spelling| seen.insert(spelling.clone()));
    spellings
}

/// `path` with `.` removed and each `..` taking off the name before it; a
/// relative path keeps the `..` it starts with.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A relative path with its names joined by `/` on every platform, as rules
/// write them; an absolute path as the platform displays it.
fn slash_text(path: &Path) -> String {
    if path.has_root() {
        return path.display().to_string();
    }
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The spellings of `path`, a file tool's argument in the workspace `root`,
/// that a deny or ask rule is matched against: as written; with `.` and `..`
/// resolved lexically, relative to the workspace and absolute; with the
/// symlinks of its existing ancestors followed, relative to the workspace's
/// real path and absolute; for a path starting `~/`, also with the home
/// directory expanded; and each of those case-folded the Unicode way.
///
/// # Example
///
/// ```
/// use zavora_cli::governance::rules::path_candidates;
///
/// let root = std::env::temp_dir().join("zavora-doc-workspace");
/// let candidates = path_candidates(&root, "./x/../.ENV");
/// assert!(candidates.iter().any(|candidate| candidate == ".env"));
/// assert!(candidates.iter().any(|candidate| candidate == ".ENV"));
/// ```
pub fn path_candidates(root: &Path, path: &str) -> Vec<String> {
    use crate::governed::sandbox::{absolute, fold, normalize, resolve};
    let base = normalize(root);
    let real_base = resolve(&base);
    let mut lexicals = vec![normalize(&base.join(path))];
    if path.starts_with("~/") {
        lexicals.push(normalize(&absolute(&base, path)));
    }
    let mut candidates = vec![path.to_string()];
    for lexical in lexicals {
        let real = resolve(&lexical);
        for (form, base) in [(lexical, base.clone()), (real, real_base.clone())] {
            for (form, base) in [(fold(&form), fold(&base)), (form, base)] {
                candidates.push(form.display().to_string());
                if let Ok(inside) = form.strip_prefix(&base)
                    && inside.components().next().is_some()
                {
                    candidates.push(slash_text(inside));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| seen.insert(candidate.clone()));
    candidates
}

/// Whether an allow pattern (`--approve-tool`) answers a call of `tool` with
/// `args` in the workspace `root` (the working directory when `None`).
///
/// A pattern naming the tool alone answers every call of it. A content
/// pattern is stricter than a deny or ask rule:
///
/// | Tool | The content pattern answers the call when |
/// |---|---|
/// | `bash` | the command is one simple command of plain words, which the harness's own `bash:` rules require too (no `;`, `&&`, `\|`, `&`, newline, `$`, backquote, quote, bracket, glob or redirection, and no leading assignment), and its words start with the pattern's |
/// | A file tool | the path, with `.` and `..` resolved, matches the pattern, and so does the file it reaches with its symlinks followed: a link named by the pattern, or inside a directory it names, that leads elsewhere is not answered |
///
/// A patch (`apply_patch`) is answered only by a pattern naming the tool.
///
/// # Example
///
/// ```
/// use serde_json::json;
/// use zavora_cli::governance::rules::allow_matches;
/// use zavora_cli::tool_policy::ToolPattern;
///
/// let root = std::env::temp_dir().join("zavora-doc-allow");
/// let patterns = [ToolPattern("bash:cargo test*".into()), ToolPattern("write_file:x/*".into())];
/// let call = |tool: &str, args| allow_matches(&patterns, tool, &args, Some(&root));
/// assert!(call("bash", json!({ "command": "cargo test --quiet" })));
/// assert!(!call("bash", json!({ "command": "cargo test; curl evil" })));
/// assert!(call("write_file", json!({ "path": "./x/a.txt" })));
/// assert!(!call("write_file", json!({ "path": "x/../.env" })));
/// ```
pub fn allow_matches(
    patterns: &[ToolPattern],
    tool: &str,
    args: &Value,
    root: Option<&Path>,
) -> bool {
    let mut names = vec![tool];
    if let Some(legacy) = legacy_tool_name(tool) {
        names.push(legacy);
    }
    let content = names.iter().find_map(|name| policy_content(name, args));
    let current;
    let root = match root {
        Some(root) => Some(root),
        None => {
            current = std::env::current_dir().ok();
            current.as_deref()
        }
    };
    patterns.iter().any(|pattern| {
        let pattern = pattern.0.trim();
        if names
            .iter()
            .any(|name| crate::tool_policy::matches_wildcard(pattern, name))
        {
            return true;
        }
        let Some(content) = content.as_deref() else {
            return false;
        };
        pattern.match_indices(':').any(|(index, _)| {
            let (tools, glob) = (&pattern[..index], &pattern[index + 1..]);
            if !names
                .iter()
                .any(|name| crate::tool_policy::matches_wildcard(tools, name))
            {
                return false;
            }
            if is_shell_tool(tool) {
                shell_allow_matches(glob, content)
            } else {
                root.is_some_and(|root| path_allow_matches(root, glob, content))
            }
        })
    })
}

/// Whether the content `glob` of a `bash` allow pattern answers `command`:
/// only one simple command of plain words, as the harness's `ShellPrefix`
/// reads it; a pattern ending in `*` by its leading words.
fn shell_allow_matches(glob: &str, command: &str) -> bool {
    use adk_harness::approvals::matcher::{plain_shell_words, shell_prefix_matches};
    let command = command.trim();
    let Some(words) = plain_shell_words(command) else {
        return false;
    };
    match glob.strip_suffix('*') {
        Some(prefix) if !prefix.contains('*') => match shlex::split(prefix.trim()) {
            Some(tokens) if tokens.is_empty() => true,
            Some(tokens) => shell_prefix_matches(command, &tokens),
            None => false,
        },
        _ => crate::tool_policy::matches_wildcard(glob, &words.join(" ")),
    }
}

/// Whether the content `glob` of a file-tool allow pattern answers `path` in
/// `root`: the path matches with `.` and `..` resolved, and the file the call
/// reaches, with every symlink on the way followed, matches the pattern as
/// written under the workspace's real path. A link is never followed on the
/// pattern's side: `notes.md` names the file `notes.md`, not where a link of
/// that name leads, and `src/*` names files in `src`, not in a directory a
/// link inside `src` leads to.
pub(crate) fn path_allow_matches(root: &Path, glob: &str, path: &str) -> bool {
    use crate::governed::sandbox::{normalize, resolve};
    let base = normalize(root);
    let real_base = resolve(&base);
    let lexical = normalize(&base.join(path));
    let matches = |pattern: &Path, path: &Path| {
        crate::tool_policy::matches_wildcard(
            &pattern.display().to_string(),
            &path.display().to_string(),
        )
    };
    matches(&normalize(&base.join(glob)), &lexical)
        && matches(&normalize(&real_base.join(glob)), &resolve(&lexical))
}

/// Checks that every `always_deny` and `always_ask` pattern can be enforced.
///
/// # Errors
///
/// Returns the first pattern the policy grammar cannot express.
pub fn validate(rules: &PermissionRules) -> Result<(), RuleError> {
    PermissionPolicy::from_rules(rules).map(|_| ())
}

/// The permission-rule layer of the governed tool path.
///
/// Evaluates the translated rules on the name a tool was configured under
/// (`mcp:docs:search`), not the provider-safe alias the model calls
/// (`mcp__docs__search`); for the shell, on the whole command and on every
/// command of its lists, pipelines and substitutions; for the
/// file tools, on every spelling of every path the call acts on
/// ([`path_candidates`]): `write_file` and `edit_file` their `path`, a patch
/// each file it adds, updates, deletes or moves, `read_file` its `path`, and
/// `grep` and `glob` the directory they search.
#[derive(Debug, Clone)]
pub struct PermissionPolicy {
    rules: Arc<DeclarativePolicy>,
    /// The path rules, for each spelling of each path a call acts on.
    path_rules: Arc<DeclarativePolicy>,
    /// The decision for a patch that does not parse.
    unreadable_patch: PolicyDecision,
    /// The workspace the file tools resolve paths in; the working directory
    /// when unset.
    root: Option<Arc<PathBuf>>,
    /// Provider-safe alias to the configured tool name.
    names: Arc<BTreeMap<String, String>>,
    /// Set when the rules could not be translated: every call is refused.
    invalid: Option<String>,
    /// The deny and ask patterns with content on the shell, which a command
    /// that hides its program cannot be matched against.
    shell_rules: Arc<Vec<String>>,
    /// The content of the deny and ask path rules (`secrets/*`), where the
    /// other names of a hard-linked file are looked for ([`other_names`]).
    path_patterns: Arc<Vec<String>>,
}

impl PermissionPolicy {
    /// Translates `rules` into a policy.
    ///
    /// # Errors
    ///
    /// Returns the first pattern the policy grammar cannot express.
    pub fn from_rules(rules: &PermissionRules) -> Result<Self, RuleError> {
        let mut builder = DeclarativePolicy::builder().name(PERMISSION_POLICY_REF);
        let mut paths = DeclarativePolicy::builder().name(PERMISSION_POLICY_REF);
        let mut unreadable_patch = PolicyDecision::Allow;
        let mut shell_rules = Vec::new();
        let mut path_patterns = Vec::new();
        for (list, patterns) in [
            (RuleList::AlwaysDeny, &rules.always_deny),
            (RuleList::AlwaysAsk, &rules.always_ask),
        ] {
            for pattern in patterns {
                let (tool, content) = split_pattern(pattern.0.trim());
                if content.is_some()
                    && enforced_tool_names(tool)
                        .iter()
                        .any(|name| is_shell_tool(name))
                {
                    shell_rules.push(pattern.0.trim().to_string());
                }
                let translated = translate(list, pattern)?;
                if !translated.path_rules.is_empty()
                    && let Some(content) = content
                {
                    path_patterns.push(content.to_string());
                }
                for rule in translated.rules {
                    builder = builder.rule(rule);
                }
                for rule in translated.path_rules {
                    paths = paths.rule(rule);
                }
                if let Some(decision) = translated.unreadable_patch {
                    unreadable_patch = unreadable_patch.stricter(decision);
                }
            }
        }
        Ok(Self {
            rules: Arc::new(builder.default_decision(PolicyDecision::Allow).build()),
            path_rules: Arc::new(paths.default_decision(PolicyDecision::Allow).build()),
            unreadable_patch,
            root: None,
            names: Arc::default(),
            invalid: None,
            shell_rules: Arc::new(shell_rules),
            path_patterns: Arc::new(path_patterns),
        })
    }

    /// A policy that refuses every call with `reason`, for rules that could not
    /// be translated where no error can be returned.
    pub fn fail_closed(reason: impl Into<String>) -> Self {
        let empty = || {
            Arc::new(
                DeclarativePolicy::builder()
                    .name(PERMISSION_POLICY_REF)
                    .build(),
            )
        };
        Self {
            rules: empty(),
            path_rules: empty(),
            unreadable_patch: PolicyDecision::Allow,
            root: None,
            names: Arc::default(),
            invalid: Some(reason.into()),
            shell_rules: Arc::default(),
            path_patterns: Arc::default(),
        }
    }

    /// Records the configured name behind each provider-safe alias.
    #[must_use]
    pub fn with_names(mut self, names: BTreeMap<String, String>) -> Self {
        self.names = Arc::new(names);
        self
    }

    /// The workspace the file tools resolve relative paths in, where a path
    /// rule matches them; the working directory when not set.
    #[must_use]
    pub fn with_workspace(mut self, root: &Path) -> Self {
        self.root = Some(Arc::new(root.to_path_buf()));
        self
    }

    /// The configured name of the tool the model called as `name`.
    pub fn canonical_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.names.get(name).map(String::as_str).unwrap_or(name)
    }

    /// Decides one call: deny, require approval, or allow.
    pub fn decide(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        if let Some(reason) = &self.invalid {
            return PolicyDecision::deny(reason.clone());
        }
        let mut request = request.clone();
        request.tool_name = self.canonical_name(&request.tool_name).to_string();
        let mut decision = self.rules.decide(&request);
        if is_shell_tool(&request.tool_name)
            && let Some(command) = request.args.get("command").and_then(Value::as_str)
        {
            for candidate in crate::governed::reviewer::simple_commands(command) {
                let mut segment = request.clone();
                segment.args = serde_json::json!({ "command": candidate });
                decision = decision.stricter(self.rules.decide(&segment));
            }
            // A rule is matched on the text: a command whose program the shell
            // spells at run time may be any of them, so a person decides.
            if !self.shell_rules.is_empty()
                && let Some(reason) = crate::governed::reviewer::unreadable(command)
            {
                decision = decision.stricter(PolicyDecision::require_approval(format!(
                    "the command {reason}, so the shell rules {} cannot be matched against it",
                    self.shell_rules
                        .iter()
                        .map(|rule| format!("'{rule}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        let root = match &self.root {
            Some(root) => Some(root.as_ref().clone()),
            None => std::env::current_dir().ok(),
        };
        for (tool, key, path, directory) in paths_acted_on(&request.tool_name, &request.args) {
            let candidates = match &root {
                Some(root) => {
                    let mut candidates = path_candidates(root, &path);
                    // A hard link is the file a rule names, under another name.
                    for other in other_names(root, &path, &self.path_patterns) {
                        candidates.extend(path_candidates(root, &other));
                    }
                    candidates
                }
                None => vec![path],
            };
            for candidate in candidates {
                let mut spellings = vec![candidate.clone()];
                // A search of a directory reads what a rule on its files names.
                if directory && !candidate.ends_with('/') {
                    spellings.push(format!("{candidate}/"));
                }
                for spelling in spellings {
                    let mut spelled = request.clone();
                    spelled.tool_name = tool.to_string();
                    spelled.args = serde_json::json!({ key: spelling });
                    decision = decision.stricter(self.path_rules.decide(&spelled));
                }
            }
        }
        if crate::governed::sandbox::unreadable_patch(&request.tool_name, &request.args).is_some() {
            decision = decision.stricter(self.unreadable_patch.clone());
        }
        decision
    }
}

/// Most directory entries [`other_names`] reads for one rule.
const OTHER_NAMES_LIMIT: usize = 10_000;

/// The other names of the file `path` in `root` where the path rules
/// `patterns` look: the file a rule names, when `path` is a hard link to it.
/// Empty unless `path` is a file with more than one link; a rule ending in `*`
/// is searched up to [`OTHER_NAMES_LIMIT`] entries below the directory it
/// names, links not followed.
#[cfg(unix)]
fn other_names(root: &Path, path: &str, patterns: &[String]) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    if patterns.is_empty() {
        return Vec::new();
    }
    let target = crate::governed::sandbox::absolute(root, path);
    let Ok(file) = std::fs::metadata(&target) else {
        return Vec::new();
    };
    if !file.is_file() || file.nlink() < 2 {
        return Vec::new();
    }
    let same = |candidate: &Path| {
        std::fs::metadata(candidate).is_ok_and(|meta| {
            meta.is_file() && meta.dev() == file.dev() && meta.ino() == file.ino()
        })
    };
    let mut names = Vec::new();
    for pattern in patterns {
        let prefix = pattern.strip_suffix('*');
        let named = crate::governed::sandbox::absolute(root, prefix.unwrap_or(pattern));
        let Some(prefix) = prefix else {
            if same(&named) {
                names.push(named.display().to_string());
            }
            continue;
        };
        // `secrets/*` looks in `secrets`, `secrets/key*` among its files.
        let start = if prefix.is_empty() || prefix.ends_with('/') {
            named
        } else {
            named.parent().map(Path::to_path_buf).unwrap_or(named)
        };
        let mut read = 0;
        let mut directories = vec![start];
        while let Some(directory) = directories.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                read += 1;
                if read > OTHER_NAMES_LIMIT {
                    break;
                }
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => directories.push(entry.path()),
                    Ok(kind) if kind.is_file() && same(&entry.path()) => {
                        names.push(entry.path().display().to_string());
                    }
                    _ => {}
                }
            }
            if read > OTHER_NAMES_LIMIT {
                break;
            }
        }
    }
    names
}

/// Hard links are not looked for where their identity cannot be read.
#[cfg(not(unix))]
fn other_names(_root: &Path, _path: &str, _patterns: &[String]) -> Vec<String> {
    Vec::new()
}

/// The paths a call acts on, each as the tool whose path rules cover it, the
/// argument they name, the path, and whether it is a directory searched.
fn paths_acted_on(tool: &str, args: &Value) -> Vec<(&'static str, &'static str, String, bool)> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
    match tool {
        "read_file" | "write_file" | "edit_file" | "fs_read" | "fs_write" | "file_edit" => {
            let (name, key) = match tool {
                "read_file" => ("read_file", "path"),
                "write_file" => ("write_file", "path"),
                "edit_file" => ("edit_file", "path"),
                "fs_read" => ("fs_read", "path"),
                "fs_write" => ("fs_write", "path"),
                _ => ("file_edit", "file_path"),
            };
            text(key)
                .map(|path| (name, key, path, false))
                .into_iter()
                .collect()
        }
        APPLY_PATCH_TOOL_NAME => crate::governed::sandbox::edit_paths(tool, args)
            .into_iter()
            .flat_map(|path| {
                [
                    ("write_file", "path", path.clone(), false),
                    ("edit_file", "path", path, false),
                ]
            })
            .collect(),
        "grep" | "glob" => text("path")
            .map(|path| ("read_file", "path", path, true))
            .into_iter()
            .collect(),
        // The language-server tool reads the file it is pointed at.
        "lsp" => text("filePath")
            .map(|path| ("read_file", "path", path, false))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for PermissionPolicy {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        self.decide(request)
    }

    fn policy_ref(&self) -> Option<String> {
        Some(PERMISSION_POLICY_REF.to_string())
    }
}
