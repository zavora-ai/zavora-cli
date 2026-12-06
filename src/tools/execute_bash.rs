use std::time::Duration;

use serde_json::{Value, json};

use super::fs_read::parse_fs_read_usize_arg;

pub const EXECUTE_BASH_DEFAULT_TIMEOUT_SECS: u64 = 20;
pub const EXECUTE_BASH_DEFAULT_RETRY_ATTEMPTS: u32 = 1;
pub const EXECUTE_BASH_DEFAULT_RETRY_DELAY_MS: u64 = 250;
pub const EXECUTE_BASH_DEFAULT_MAX_OUTPUT_CHARS: usize = 8000;
pub const EXECUTE_BASH_MAX_OUTPUT_CHARS_LIMIT: usize = 20000;
pub const EXECUTE_BASH_DENIED_PATTERNS: &[&str] = &[
    "rm -rf", "mkfs", "shutdown", "reboot", "poweroff", "halt", ":(){", "dd if=",
];

/// Characters that give a command line meaning beyond plain words: expansion,
/// substitution, redirection, lists, subshells, globbing, comments and escapes.
/// A command containing any of them is not judged here; it needs approval.
const SHELL_SYNTAX_CHARS: &[char] = &[
    '$', '`', '<', '>', ';', '&', '(', ')', '{', '}', '\\', '#', '*', '?', '[', ']', '!', '\n',
    '\r', '\'', '"',
];

/// Commands that run without approval when every argument passes the checks in
/// [`is_read_only_command`]. Each one reads files or prints facts and has no
/// option that writes a file, runs a program or changes configuration, other
/// than those [`argument_is_refused`] rejects.
pub const READONLY_COMMANDS: &[&str] = &[
    "ls",
    "cat",
    "echo",
    "pwd",
    "which",
    "head",
    "tail",
    "find",
    "grep",
    "rg",
    "wc",
    "stat",
    "file",
    "diff",
    "sort",
    "uniq",
    "tr",
    "cut",
    "uname",
    "whoami",
    "id",
    "date",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "sha256sum",
    "md5sum",
    "du",
    "df",
];

/// Git subcommands that only read the repository with the options
/// [`argument_is_refused`] allows. `branch`, `remote`, `stash` and `reflog`
/// are read-only only in the listing forms checked in [`git_form_is_read_only`].
pub const READONLY_GIT_SUBCOMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "blame",
    "shortlog",
    "describe",
    "rev-parse",
    "rev-list",
    "ls-files",
    "ls-tree",
    "cat-file",
    "diff-tree",
    "diff-files",
    "diff-index",
    "merge-base",
    "grep",
    "count-objects",
    "name-rev",
    "for-each-ref",
    "whatchanged",
    "cherry",
    "branch",
    "remote",
    "stash",
    "reflog",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteBashRequest {
    pub command: String,
    pub approved: bool,
    pub allow_dangerous: bool,
    pub timeout_secs: u64,
    pub retry_attempts: u32,
    pub retry_delay_ms: u64,
    pub max_output_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteBashToolError {
    pub code: &'static str,
    pub message: String,
}

impl ExecuteBashToolError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteBashPolicyDecision {
    pub read_only_auto_allow: bool,
}

pub fn execute_bash_error_payload(
    command: &str,
    err: ExecuteBashToolError,
    attempts: u32,
) -> Value {
    json!({
        "status": "error",
        "kind": "execute_bash",
        "code": err.code,
        "error": err.message,
        "command": command,
        "attempts": attempts
    })
}

pub fn parse_execute_bash_u64_arg(
    args: &Value,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ExecuteBashToolError> {
    let Some(value) = args.get(key) else {
        return Ok(default);
    };
    let Some(parsed) = value.as_u64() else {
        return Err(ExecuteBashToolError::new(
            "invalid_args",
            format!("'{key}' must be a positive integer"),
        ));
    };
    if parsed < min || parsed > max {
        return Err(ExecuteBashToolError::new(
            "invalid_args",
            format!("'{key}' must be between {min} and {max}"),
        ));
    }
    Ok(parsed)
}

pub fn parse_execute_bash_request(
    args: &Value,
) -> Result<ExecuteBashRequest, ExecuteBashToolError> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if command.is_empty() {
        return Err(ExecuteBashToolError::new(
            "invalid_args",
            "'command' is required for execute_bash",
        ));
    }

    let max_output_chars = parse_fs_read_usize_arg(
        args,
        "max_output_chars",
        EXECUTE_BASH_DEFAULT_MAX_OUTPUT_CHARS,
        128,
        EXECUTE_BASH_MAX_OUTPUT_CHARS_LIMIT,
    )
    .map_err(|err| ExecuteBashToolError::new(err.code, err.message))?;

    Ok(ExecuteBashRequest {
        command,
        approved: args
            .get("approved")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_dangerous: args
            .get("allow_dangerous")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        timeout_secs: parse_execute_bash_u64_arg(
            args,
            "timeout_secs",
            EXECUTE_BASH_DEFAULT_TIMEOUT_SECS,
            1,
            120,
        )?,
        retry_attempts: parse_execute_bash_u64_arg(
            args,
            "retry_attempts",
            EXECUTE_BASH_DEFAULT_RETRY_ATTEMPTS as u64,
            1,
            5,
        )? as u32,
        retry_delay_ms: parse_execute_bash_u64_arg(
            args,
            "retry_delay_ms",
            EXECUTE_BASH_DEFAULT_RETRY_DELAY_MS,
            0,
            5000,
        )?,
        max_output_chars,
    })
}

/// True when `command` may run without approval: a pipeline of allowlisted
/// commands whose every argument is a plain word, whose options cannot write,
/// execute or reconfigure anything, and whose paths stay inside the workspace.
///
/// Anything the check cannot read with certainty — quoting, expansion,
/// redirection, globbing, lists, a path it cannot place — answers false, which
/// means "ask", never "deny".
pub fn is_read_only_command(command: &str) -> bool {
    let Some(root) = std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.canonicalize().ok())
    else {
        return false;
    };
    is_read_only_command_in(command, &root)
}

/// [`is_read_only_command`] with an explicit workspace root, which is also the
/// directory relative paths are resolved against.
pub fn is_read_only_command_in(command: &str, root: &std::path::Path) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() || trimmed.contains(SHELL_SYNTAX_CHARS) {
        return false;
    }

    // `cat .env` exfiltrates a credential that `fs_read` refuses, so the shell
    // must refuse it too. Requirement 7.4, 7.5; Property 6.
    if !crate::tools::secret_policy::scan_command(trimmed).is_contained() {
        return false;
    }

    // With quoting and every other shell syntax character excluded above,
    // whitespace splitting is exactly how the shell will split the words.
    let words = trimmed.split_whitespace().collect::<Vec<_>>();
    let mut segments = Vec::new();
    let mut current = Vec::new();
    for word in words {
        // A leading `~`, or one after `=` or `:`, expands to the home directory.
        // Elsewhere (`HEAD~1`) it is literal.
        if word.starts_with('~') || word.contains("=~") || word.contains(":~") {
            return false;
        }
        if word == "|" {
            if current.is_empty() {
                return false;
            }
            segments.push(std::mem::take(&mut current));
        } else if word.contains('|') {
            return false;
        } else {
            current.push(word);
        }
    }
    if current.is_empty() {
        return false;
    }
    segments.push(current);

    segments
        .iter()
        .all(|segment| segment_is_read_only(segment, root))
}

fn segment_is_read_only(words: &[&str], root: &std::path::Path) -> bool {
    let Some((&program, args)) = words.split_first() else {
        return false;
    };
    if program == "git" {
        return git_form_is_read_only(args, root);
    }
    if !READONLY_COMMANDS.contains(&program) {
        return false;
    }
    if args
        .iter()
        .any(|argument| argument_is_refused(program, argument))
    {
        return false;
    }

    let positional = args
        .iter()
        .filter(|argument| !argument.starts_with('-'))
        .count();
    match program {
        // `uniq INPUT OUTPUT` writes OUTPUT.
        "uniq" if positional > 1 => return false,
        // `date MMDDhhmm` and `date -s` set the clock; only `+FORMAT` and `-u` read it.
        "date" if args.iter().any(|a| !a.starts_with('+') && *a != "-u") => return false,
        _ => {}
    }

    // The first operand of grep and rg is a pattern, not a path, unless the
    // pattern comes from `-e`/`-f`. Every other operand, and every
    // `--option=value`, is checked as a path.
    let pattern_from_option = args.iter().any(|a| {
        matches!(*a, "-e" | "-f" | "--file" | "--regexp")
            || a.starts_with("--regexp=")
            || a.starts_with("--file=")
    });
    let mut skipped_pattern = !matches!(program, "grep" | "rg") || pattern_from_option;
    for argument in args {
        if let Some(value) = argument
            .strip_prefix("--")
            .and_then(|rest| rest.split_once('=').map(|(_, v)| v))
        {
            if !path_stays_inside(value, root) {
                return false;
            }
            continue;
        }
        if argument.starts_with('-') {
            // A short option with a value attached (`-f../x`) cannot be placed.
            if argument.contains('/') || argument.contains("..") {
                return false;
            }
            continue;
        }
        if !skipped_pattern {
            skipped_pattern = true;
            continue;
        }
        if !path_stays_inside(argument, root) {
            return false;
        }
    }
    true
}

/// Options that make an otherwise read-only command write a file, run a
/// program or read something other than its operands.
fn argument_is_refused(program: &str, argument: &str) -> bool {
    let long = |name: &str| argument == name || argument.starts_with(&format!("{name}="));
    match program {
        "find" => matches!(
            argument,
            "-exec"
                | "-execdir"
                | "-ok"
                | "-okdir"
                | "-delete"
                | "-fprint"
                | "-fprint0"
                | "-fprintf"
                | "-fls"
        ),
        // `sort -o FILE`, including clustered short options such as `-uo`.
        "sort" => {
            long("--output")
                || long("--compress-program")
                || (argument.starts_with('-')
                    && !argument.starts_with("--")
                    && argument.contains('o'))
        }
        // `rg --pre CMD` runs CMD on every file; `-z` runs decompressors.
        "rg" => long("--pre") || long("--pre-glob") || argument == "-z" || long("--search-zip"),
        "grep" => argument == "-P" || long("--perl-regexp"),
        _ => false,
    }
}

/// Git's read-only subcommands, without the global options (`-c`, `-C`,
/// `--exec-path`) and per-command options that run programs, write files or
/// read outside the repository.
fn git_form_is_read_only(args: &[&str], root: &std::path::Path) -> bool {
    let Some((&subcommand, rest)) = args.split_first() else {
        return false;
    };
    if !READONLY_GIT_SUBCOMMANDS.contains(&subcommand) {
        return false;
    }
    let refused = |argument: &&str| {
        let long = |name: &str| *argument == name || argument.starts_with(&format!("{name}="));
        long("--output")
            || long("--ext-diff")
            || long("--no-index")
            || long("--open-files-in-pager")
            || argument.starts_with("-O")
            || long("--exec")
            || long("--upload-pack")
            || long("--receive-pack")
            || long("--config-env")
    };
    if rest.iter().any(refused) {
        return false;
    }
    let only = |allowed: &[&str]| rest.iter().all(|argument| allowed.contains(argument));
    let listing = match subcommand {
        "branch" => only(&[
            "-a",
            "--all",
            "-r",
            "--remotes",
            "-v",
            "-vv",
            "--verbose",
            "--list",
            "-l",
            "--show-current",
        ]),
        "remote" => only(&["-v", "--verbose"]),
        "stash" => matches!(rest.first(), Some(&"list") | Some(&"show")),
        "reflog" => matches!(rest.first(), None | Some(&"show")),
        _ => true,
    };
    listing
        && rest
            .iter()
            .filter(|argument| !argument.starts_with('-'))
            .all(|argument| path_stays_inside(argument, root))
        && rest.iter().all(|argument| {
            argument
                .strip_prefix("--")
                .and_then(|r| r.split_once('=').map(|(_, v)| v))
                .is_none_or(|value| path_stays_inside(value, root))
        })
}

/// True when `word`, read as a path relative to `root`, names something inside
/// `root`. Existing paths are resolved through symlinks, as `fs_read` resolves
/// them; paths that do not exist are judged lexically, which is safe because a
/// read-only command cannot create them.
fn path_stays_inside(word: &str, root: &std::path::Path) -> bool {
    let candidate = std::path::Path::new(word);
    let absolute = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let resolved = absolute
        .canonicalize()
        .unwrap_or_else(|_| crate::tools::secret_policy::normalize_lexically(&absolute));
    resolved.starts_with(root)
}

pub fn matched_denied_pattern(command: &str) -> Option<&'static str> {
    let normalized = command.trim().to_ascii_lowercase();
    EXECUTE_BASH_DENIED_PATTERNS
        .iter()
        .copied()
        .find(|pattern| normalized.contains(pattern))
}

pub fn evaluate_execute_bash_policy(
    request: &ExecuteBashRequest,
) -> Result<ExecuteBashPolicyDecision, ExecuteBashToolError> {
    // Read-only fast path first. `is_read_only_command` refuses any shell
    // syntax, options that write or execute, and paths outside the workspace,
    // so running it before the escalation pipeline lets `ls | wc -l` skip
    // approval without widening what counts as read-only. Property 10.
    if is_read_only_command(&request.command) {
        return Ok(ExecuteBashPolicyDecision {
            read_only_auto_allow: true,
        });
    }

    // Everything else goes through security validation.
    match super::bash_security::validate_bash_command(&request.command) {
        super::bash_security::SecurityResult::Deny(reason) => {
            if !request.allow_dangerous {
                return Err(ExecuteBashToolError::new(
                    "denied_command",
                    format!(
                        "execute_bash denied: {}. The command is on the shell denylist and is not run through the agent; run it yourself if it is intended.",
                        reason
                    ),
                ));
            }
            if !request.approved {
                return Err(ExecuteBashToolError::new(
                    "approval_required",
                    format!("execute_bash requires approved=true: {}", reason),
                ));
            }
            return Ok(ExecuteBashPolicyDecision {
                read_only_auto_allow: false,
            });
        }
        super::bash_security::SecurityResult::Ask(reason) => {
            if !request.approved {
                return Err(ExecuteBashToolError::new(
                    "approval_required",
                    format!("execute_bash requires approval: {}", reason),
                ));
            }
        }
        super::bash_security::SecurityResult::Allow(_) => {
            return Ok(ExecuteBashPolicyDecision {
                read_only_auto_allow: true,
            });
        }
        super::bash_security::SecurityResult::Passthrough => {}
    }

    // Legacy denied patterns (kept for backward compat, catches rm -rf etc.)
    if let Some(pattern) = matched_denied_pattern(&request.command) {
        if !request.allow_dangerous {
            return Err(ExecuteBashToolError::new(
                "denied_command",
                format!(
                    "execute_bash denied command due to blocked pattern '{pattern}'. The command is on the shell denylist and is not run through the agent; run it yourself if it is intended."
                ),
            ));
        }
        if !request.approved {
            return Err(ExecuteBashToolError::new(
                "approval_required",
                "execute_bash requires approved=true for dangerous command override",
            ));
        }
        return Ok(ExecuteBashPolicyDecision {
            read_only_auto_allow: false,
        });
    }

    if is_read_only_command(&request.command) {
        return Ok(ExecuteBashPolicyDecision {
            read_only_auto_allow: true,
        });
    }

    if !request.approved {
        return Err(ExecuteBashToolError::new(
            "approval_required",
            "execute_bash requires approved=true for non-read-only commands",
        ));
    }

    Ok(ExecuteBashPolicyDecision {
        read_only_auto_allow: false,
    })
}

pub fn truncate_text(text: &str, max_chars: usize) -> (String, bool) {
    let mut iter = text.chars();
    let truncated = iter.by_ref().take(max_chars).collect::<String>();
    if iter.next().is_some() {
        (truncated, true)
    } else {
        (text.to_string(), false)
    }
}

/// Kills a process group when dropped.
///
/// The timeout branch can kill explicitly, but cancellation cannot: when the
/// Workspace aborts a turn the future is dropped without running any of its
/// remaining code. `kill_on_drop` reaps the direct `sh` process, and this guard
/// reaps everything `sh` started, so Esc and a timeout leave the machine in the
/// same state. Requirement 4.9, 8.5.
struct ProcessGroupGuard {
    pgid: Option<u32>,
}

impl ProcessGroupGuard {
    fn new(pgid: Option<u32>) -> Self {
        Self { pgid }
    }

    /// Disarm after a clean exit; there is nothing left to kill.
    fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            unsafe {
                libc::kill(-(pgid as i32), libc::SIGKILL);
            }
        }
    }
}

/// Terminate a child and everything it spawned.
///
/// Killing only the direct child leaves grandchildren running: `sh -c "sleep 60 &"`
/// returns immediately while the sleep survives. The child is spawned into its
/// own process group so the whole tree can be signalled at once.
#[cfg(unix)]
fn kill_process_tree(child: &tokio::process::Child) {
    if let Some(pid) = child.id() {
        // Negative pid targets the process group. SIGKILL rather than SIGTERM:
        // the command has already exceeded its deadline, and a handler that
        // ignores SIGTERM would keep it alive past the tool's return.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_tree(_child: &tokio::process::Child) {
    // `kill_on_drop` handles the direct child on other platforms.
}

pub async fn run_execute_bash_once(
    command: &str,
    timeout_secs: u64,
) -> Result<std::process::Output, ExecuteBashToolError> {
    use tokio::io::AsyncReadExt;

    let mut builder = tokio::process::Command::new("sh");
    builder
        // `-c`, not `-lc`. A login shell sources the user's profile, which can
        // reset PATH and LD_PRELOAD — exactly the environment manipulation the
        // security validators refuse to allow in the command itself.
        .arg("-c")
        .arg(command)
        // Without this, a dropped future leaves the process running while the
        // tool reports a timeout.
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    #[cfg(unix)]
    {
        // Own process group, so the timeout path can reap grandchildren.
        builder.process_group(0);
    }

    let mut child = builder
        .spawn()
        .map_err(|_| ExecuteBashToolError::new("io_error", "failed to launch shell command"))?;

    // Armed for every exit path, including cancellation.
    let mut group_guard = ProcessGroupGuard::new(child.id());

    // Drain the pipes concurrently. A command that fills the pipe buffer would
    // otherwise block forever waiting for a reader that never runs, and the
    // timeout would fire on a process that was only ever starved.
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_reader = tokio::spawn(async move {
        let mut buffer = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buffer).await;
        }
        buffer
    });
    let stderr_reader = tokio::spawn(async move {
        let mut buffer = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buffer).await;
        }
        buffer
    });

    // `wait` borrows rather than consumes, so the handle survives the timeout
    // branch and the tree can actually be killed before returning.
    let status = match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(_)) => {
            return Err(ExecuteBashToolError::new(
                "io_error",
                "failed to launch shell command",
            ));
        }
        Err(_) => {
            // Kill before returning, so "timed out" is a true statement about
            // the state of the machine and not just about this future.
            kill_process_tree(&child);
            let _ = child.kill().await;
            stdout_reader.abort();
            stderr_reader.abort();
            return Err(ExecuteBashToolError::new(
                "timeout",
                format!("command timed out after {timeout_secs}s"),
            ));
        }
    };

    // Exited on its own; nothing left to reap.
    group_guard.disarm();

    let stdout = stdout_reader.await.unwrap_or_default();
    let stderr = stderr_reader.await.unwrap_or_default();

    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

pub fn execute_bash_output_payload(
    request: &ExecuteBashRequest,
    policy: &ExecuteBashPolicyDecision,
    attempts: u32,
    output: std::process::Output,
) -> Value {
    let stdout_text = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr_text = String::from_utf8_lossy(&output.stderr).to_string();
    let (stdout, stdout_truncated) = truncate_text(&stdout_text, request.max_output_chars);
    let (stderr, stderr_truncated) = truncate_text(&stderr_text, request.max_output_chars);

    if output.status.success() {
        return json!({
            "status": "ok",
            "kind": "execute_bash",
            "command": request.command,
            "attempts": attempts,
            "exit_code": output.status.code().unwrap_or(0),
            "read_only_auto_allow": policy.read_only_auto_allow,
            "stdout": stdout,
            "stderr": stderr,
            "stdout_truncated": stdout_truncated,
            "stderr_truncated": stderr_truncated
        });
    }

    json!({
        "status": "error",
        "kind": "execute_bash",
        "code": "command_failed",
        "error": format!("command exited with non-zero status: {}", output.status),
        "command": request.command,
        "attempts": attempts,
        "exit_code": output.status.code().unwrap_or(-1),
        "read_only_auto_allow": policy.read_only_auto_allow,
        "stdout": stdout,
        "stderr": stderr,
        "stdout_truncated": stdout_truncated,
        "stderr_truncated": stderr_truncated
    })
}

pub async fn execute_bash_tool_response(args: &Value) -> Value {
    let request = match parse_execute_bash_request(args) {
        Ok(request) => request,
        Err(err) => return execute_bash_error_payload("<missing>", err, 0),
    };
    let policy = match evaluate_execute_bash_policy(&request) {
        Ok(decision) => decision,
        Err(err) => return execute_bash_error_payload(&request.command, err, 0),
    };

    let mut attempts = 0u32;
    let mut last_error: Option<ExecuteBashToolError> = None;

    while attempts < request.retry_attempts {
        attempts += 1;
        match run_execute_bash_once(&request.command, request.timeout_secs).await {
            Ok(output) => {
                let payload = execute_bash_output_payload(&request, &policy, attempts, output);
                let failed = payload
                    .get("status")
                    .and_then(Value::as_str)
                    .map(|status| status.eq_ignore_ascii_case("error"))
                    .unwrap_or(false);
                if !failed || attempts >= request.retry_attempts {
                    return payload;
                }
                last_error = Some(ExecuteBashToolError::new(
                    "command_failed",
                    payload
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("command failed"),
                ));
            }
            Err(err) => {
                // A timeout must not be retried. The process was killed, but
                // the work it had already done is not undone, so re-running a
                // non-idempotent command would apply it twice. Requirement 8.6.
                if err.code == "timeout" {
                    return execute_bash_error_payload(&request.command, err, attempts);
                }
                last_error = Some(err);
            }
        }

        if attempts < request.retry_attempts && request.retry_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(request.retry_delay_ms)).await;
        }
    }

    execute_bash_error_payload(
        &request.command,
        last_error.unwrap_or_else(|| {
            ExecuteBashToolError::new("internal_error", "execute_bash failed unexpectedly")
        }),
        attempts,
    )
}

#[cfg(test)]
mod containment_tests {
    use super::*;

    /// Property 6: a command is not read-only merely because it does not
    /// mutate anything. `cat .env` exfiltrates a credential that `fs_read`
    /// refuses, so the shell fast path must refuse it too.
    #[test]
    fn reading_a_denied_file_is_not_read_only() {
        assert!(!is_read_only_command("cat .env"));
        assert!(!is_read_only_command("cat ./.env"));
        assert!(!is_read_only_command("cat docs/../.env"));
        assert!(!is_read_only_command("cat .env.production"));
        assert!(!is_read_only_command("head -n 5 .env.local"));
        assert!(!is_read_only_command("strings .env"));
        assert!(!is_read_only_command("xxd .git/index"));
        assert!(!is_read_only_command("cat .zavora/config.toml"));
    }

    /// Property 6: no auto-approved command may print the environment.
    #[test]
    fn environment_dumping_commands_are_never_read_only() {
        assert!(!is_read_only_command("env"));
        assert!(!is_read_only_command("printenv"));
        assert!(!is_read_only_command("printenv OPENAI_API_KEY"));
        assert!(!is_read_only_command("/usr/bin/env"));
        assert!(!READONLY_COMMANDS.contains(&"env"));
        assert!(!READONLY_COMMANDS.contains(&"printenv"));
    }

    #[test]
    fn ordinary_read_only_commands_still_pass() {
        assert!(is_read_only_command("ls -la"));
        assert!(is_read_only_command("cat README.md"));
        assert!(is_read_only_command("git status"));
        assert!(is_read_only_command("wc -l src/main.rs"));
    }

    /// Property 6, negative side: containment must not swallow legitimate
    /// files whose names merely resemble a denied one.
    #[test]
    fn similar_file_names_remain_readable() {
        assert!(is_read_only_command("cat .envrc"));
        assert!(is_read_only_command("cat notes/environment.md"));
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    /// Property 8: after a timeout, nothing the command started is still alive.
    ///
    /// The command writes a marker file after sleeping. If the process survived
    /// the timeout, the marker appears; a dead process cannot write it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_command_leaves_no_surviving_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("survived");
        let command = format!("sleep 3; touch {}", marker.display());

        let error = run_execute_bash_once(&command, 1)
            .await
            .expect_err("command should time out");
        assert_eq!(error.code, "timeout", "{error:?}");

        // Well past the command's own sleep. If the process outlived the tool,
        // the marker exists by now.
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(
            !marker.exists(),
            "the timed-out process survived and wrote {}",
            marker.display()
        );
    }

    /// Property 8: grandchildren are reaped too. `sh -c "cmd &"` returns
    /// immediately, so killing only the direct child would leak the background
    /// job.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_backgrounded_grandchild_is_reaped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("grandchild");
        // The outer shell stays alive so the tool times out; the inner job is a
        // separate process in the same group.
        let command = format!("(sleep 2; touch {}) & sleep 5", marker.display());

        let error = run_execute_bash_once(&command, 1)
            .await
            .expect_err("command should time out");
        assert_eq!(error.code, "timeout");

        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !marker.exists(),
            "a backgrounded grandchild survived and wrote {}",
            marker.display()
        );
    }

    /// Property 9: a timed-out command runs exactly once, even with retries
    /// configured. Each attempt appends a line; the file must have one.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_command_is_not_retried() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = dir.path().join("attempts");
        let command = format!("echo attempt >> {}; sleep 3", ledger.display());

        let args = json!({
            "command": command,
            "approved": true,
            "timeout_secs": 1,
            "retry_attempts": 3,
            "retry_delay_ms": 0
        });

        let response = execute_bash_tool_response(&args).await;
        assert_eq!(
            response.get("code").and_then(Value::as_str),
            Some("timeout"),
            "{response}"
        );
        assert_eq!(
            response.get("attempts").and_then(Value::as_u64),
            Some(1),
            "a timed-out command was retried: {response}"
        );

        let recorded = std::fs::read_to_string(&ledger).unwrap_or_default();
        assert_eq!(
            recorded.lines().count(),
            1,
            "command body ran more than once: {recorded:?}"
        );
    }

    /// A successful command still returns its output through the new pipe
    /// draining path.
    #[tokio::test]
    async fn a_successful_command_returns_its_output() {
        let output = run_execute_bash_once("echo hello", 10)
            .await
            .expect("command should succeed");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hello");
    }

    /// Output larger than a pipe buffer must not deadlock. 256 KiB exceeds the
    /// typical 64 KiB pipe capacity, so this fails if the pipes are not drained
    /// concurrently with the wait.
    #[tokio::test]
    async fn large_output_does_not_deadlock() {
        let output = run_execute_bash_once("head -c 262144 /dev/zero | tr '\\0' 'x'", 20)
            .await
            .expect("command should succeed");
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 262_144);
    }

    /// Property 8, cancellation side: aborting the task must reap the tree too,
    /// not just the direct child. This is the Esc path in the Workspace.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_command_leaves_no_surviving_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("cancel_survived");
        let command = format!("(sleep 2; touch {}) & sleep 5", marker.display());

        let handle = tokio::spawn(async move { run_execute_bash_once(&command, 30).await });
        // Let the shell start and spawn its background job.
        tokio::time::sleep(Duration::from_millis(400)).await;
        handle.abort();
        let _ = handle.await;

        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !marker.exists(),
            "a cancelled command's grandchild survived and wrote {}",
            marker.display()
        );
    }

    /// A non-login shell must not source the user's profile, which is what
    /// makes the PATH and LD_PRELOAD validators meaningful.
    #[tokio::test]
    async fn the_shell_is_not_a_login_shell() {
        // `$-` contains 'l' for a login shell. `sh -c` must not.
        let output =
            run_execute_bash_once("case \"$-\" in *l*) echo login;; *) echo plain;; esac", 10)
                .await
                .expect("command should succeed");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "plain");
    }
}

#[cfg(test)]
mod fast_path_order_tests {
    use super::*;

    fn request(command: &str) -> ExecuteBashRequest {
        parse_execute_bash_request(&json!({ "command": command })).expect("valid request")
    }

    /// Property 10: a read-only command is auto-approved even when it contains
    /// a pipe, which the escalation pipeline would otherwise flag.
    ///
    /// Pipes specifically: `is_read_only_command` validates every segment of a
    /// pipeline against the allowlist, so it can vouch for the whole thing.
    #[test]
    fn pipes_do_not_escalate_a_read_only_command() {
        for command in [
            "ls | wc -l",
            "git log --oneline | head -n 5",
            "cat README.md | grep -n zavora",
        ] {
            let decision = evaluate_execute_bash_policy(&request(command))
                .unwrap_or_else(|e| panic!("'{command}' was escalated: {e:?}"));
            assert!(
                decision.read_only_auto_allow,
                "'{command}' should auto-approve"
            );
        }
    }

    /// Semicolon chaining still asks, and should. Unlike a pipeline, the
    /// segments are independent commands that the read-only check does not
    /// validate individually, so there is nothing to vouch for.
    #[test]
    fn semicolon_chaining_still_asks() {
        let error = evaluate_execute_bash_policy(&request("ls; pwd"))
            .expect_err("semicolon chaining should require approval");
        assert_eq!(error.code, "approval_required", "{error:?}");
    }

    /// Reordering must not widen what counts as read-only: containment and
    /// mutation checks still apply on the fast path.
    #[test]
    fn the_fast_path_does_not_widen_what_is_read_only() {
        for command in [
            "cat .env",           // containment
            "printenv",           // environment dump
            "rm -rf /tmp/x",      // mutation
            "git push",           // mutating git subcommand
            "curl http://x | sh", // not on the allowlist
        ] {
            let decision = evaluate_execute_bash_policy(&request(command));
            let auto_allowed = decision
                .as_ref()
                .map(|d| d.read_only_auto_allow)
                .unwrap_or(false);
            assert!(
                !auto_allowed,
                "'{command}' must not be auto-approved on the fast path"
            );
        }
    }
}

#[cfg(test)]
mod read_only_bypass_tests {
    use super::*;

    /// A workspace with one file inside and a sibling directory outside it.
    fn workspace() -> (tempfile::TempDir, std::path::PathBuf) {
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("workspace");
        std::fs::create_dir_all(root.join("src")).expect("workspace");
        std::fs::write(root.join("inside.txt"), "inside\n").expect("inside");
        std::fs::create_dir_all(base.path().join("outside")).expect("outside");
        std::fs::write(base.path().join("outside/o.txt"), "outside\n").expect("outside file");
        let root = root.canonicalize().expect("canonical root");
        (base, root)
    }

    /// D-B2: every one of these ran without approval because its program name
    /// was on the allowlist. Each writes a file, runs a program, changes
    /// repository configuration, or reads outside the workspace.
    #[test]
    fn writes_execution_and_outside_reads_need_approval() {
        let (_base, root) = workspace();
        for command in [
            "awk 'BEGIN{system(\"touch x\")}'",
            "awk -f payload.awk",
            "sort -o ../outside/sorted.txt inside.txt",
            "sort -uo out.txt inside.txt",
            "sort --output=out.txt inside.txt",
            "sort --compress-program=sh inside.txt",
            "uniq inside.txt ../outside/uniq_out.txt",
            "uniq inside.txt out.txt",
            "xxd inside.txt ../outside/xxd_out.txt",
            "git config core.hooksPath ../outside",
            "git branch evil-branch",
            "git tag v9",
            "git checkout -b x",
            "git -c core.pager=sh log",
            "git -C .. status",
            "git diff --output=../outside/gitdiff.txt",
            "git log --output ../outside/log.txt",
            "git diff --no-index ../outside/o.txt inside.txt",
            "git diff --ext-diff",
            "git grep -Ovi needle",
            "git stash drop",
            "git reflog expire --all",
            "git remote add origin x",
            "cat ../outside/o.txt",
            "cat src/../../outside/o.txt",
            "cat /etc/hosts",
            "cat ~/notes.txt",
            "head --lines=5 ../outside/o.txt",
            "grep -f ../outside/o.txt inside.txt",
            "grep -e needle ../outside/o.txt",
            "rg --pre=sh needle",
            "rg --pre sh needle",
            "rg -z needle",
            "find . -exec rm {} ;",
            "find . -delete",
            "find . -fprint ../outside/list.txt",
            "date -s 2020-01-01",
            "echo $(id)",
            "cat {../outside/o.txt,inside.txt}",
            "cat inside.txt > copy.txt",
            "ls; rm inside.txt",
            "ls && rm inside.txt",
            "ls | sh",
            "ls|sh",
            "ls *",
            "cat 'inside.txt'",
            "FOO=bar ls",
            "/bin/ls",
            "less inside.txt",
            "jq -n env",
        ] {
            assert!(
                !is_read_only_command_in(command, &root),
                "'{command}' must need approval"
            );
        }
    }

    /// D-B2: a path that resolves outside the workspace through a symlink is
    /// treated as `fs_read` treats it.
    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_workspace_needs_approval() {
        let (base, root) = workspace();
        std::os::unix::fs::symlink(base.path().join("outside/o.txt"), root.join("link.txt"))
            .expect("symlink");
        assert!(!is_read_only_command_in("cat link.txt", &root));
        assert!(is_read_only_command_in("cat inside.txt", &root));
    }

    /// The plain reads the fast path exists for still run without approval.
    #[test]
    fn plain_reads_inside_the_workspace_still_pass() {
        let (_base, root) = workspace();
        for command in [
            "ls -la",
            "ls src",
            "pwd",
            "cat inside.txt",
            "wc -l inside.txt",
            "head -n 5 inside.txt",
            "grep -rn TODO src",
            "rg -n needle src",
            "find . -name inside.txt",
            "sort -n inside.txt",
            "sort -n inside.txt | uniq -c | head -n 3",
            "git status",
            "git status --short",
            "git log --oneline -n 5",
            "git diff HEAD~1 --stat",
            "git branch --show-current",
            "git remote -v",
            "git stash list",
            "date +%Y-%m-%d",
            "du -sh .",
        ] {
            assert!(
                is_read_only_command_in(command, &root),
                "'{command}' should not need approval"
            );
        }
    }
}
