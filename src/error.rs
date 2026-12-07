use anyhow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCategory {
    Provider,
    Session,
    Tooling,
    Input,
    Internal,
    /// The run stopped with calls held for approval.
    Held,
}

impl ErrorCategory {
    pub fn code(self) -> &'static str {
        match self {
            ErrorCategory::Provider => "PROVIDER",
            ErrorCategory::Session => "SESSION",
            ErrorCategory::Tooling => "TOOLING",
            ErrorCategory::Input => "INPUT",
            ErrorCategory::Internal => "INTERNAL",
            ErrorCategory::Held => "HELD",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            ErrorCategory::Provider => {
                "Set the provider's key the message names (or store it with zavora-cli setup), or choose another provider with --provider; ollama needs no key."
            }
            ErrorCategory::Session => {
                "Check --session-backend/--session-db-url and run migrate for sqlite sessions."
            }
            ErrorCategory::Tooling => {
                "Review tool configuration and retry with RUST_LOG=info for detailed tool/runtime logs."
            }
            ErrorCategory::Input => {
                "Correct what the message names: a flag (zavora-cli --help lists them), the prompt, or a setting in the configuration file it names."
            }
            ErrorCategory::Internal => {
                "Retry with RUST_LOG=debug. If it persists, capture logs and open an issue."
            }
            ErrorCategory::Held => {
                "Run zavora-cli approvals list, approve or deny each call, then zavora-cli approvals resume, with the run's --session-id when it named one."
            }
        }
    }

    /// The hint for `err`, more precise than its category's where the message
    /// says more.
    pub fn hint_for(self, err: &anyhow::Error) -> &'static str {
        let message = format!("{err:#}");
        if self == ErrorCategory::Session && message.contains("has nothing to resume") {
            return "Check the session: approvals resume continues the --session-id a run held \
                    calls in, and zavora-cli approvals list shows what a session holds.";
        }
        if self == ErrorCategory::Held && message.contains(" --run ") {
            return "Decide each call the agent run holds with zavora-cli approvals approve N \
                    --run RUN (or deny), then continue it with zavora-cli agents resume RUN.";
        }
        if self == ErrorCategory::Input && message.contains("Resume it from ") {
            return "Run the command from the directory the message names: a held call, and the \
                    session holding it, continue only where the call was held.";
        }
        if self == ErrorCategory::Tooling && message.contains("did not complete when resumed") {
            return "Nothing was changed for those calls. Check the files they name (a file that \
                    changed must be read again), then ask again for the change.";
        }
        self.hint()
    }

    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCategory::Provider => 10,
            ErrorCategory::Session => 11,
            ErrorCategory::Tooling => 12,
            ErrorCategory::Input => 42,
            ErrorCategory::Internal => 70,
            ErrorCategory::Held => 20,
        }
    }
}

/// An error whose output the command already wrote, such as a held run's
/// result document: the structured output formats print nothing more for it,
/// and its message still sets the category and the exit code.
#[derive(Debug)]
pub struct Reported(pub String);

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Reported {}

/// `err`, marked as already written to the structured output.
pub fn reported(err: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(Reported(err.to_string()))
}

/// Whether the structured output already carries `err`.
pub fn is_reported(err: &anyhow::Error) -> bool {
    err.downcast_ref::<Reported>().is_some()
}

/// A mistake in what the person asked for (a missing folder, a run in the
/// wrong state, an address the server cannot use): exit code 42, never an
/// internal error.
#[derive(Debug)]
pub struct InputError(pub String);

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InputError {}

/// An [`InputError`] with `message`.
pub fn input_error(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(InputError(message.into()))
}

pub fn categorize_error(err: &anyhow::Error) -> ErrorCategory {
    let msg = format!("{err:#}").to_ascii_lowercase();

    if msg.starts_with("held for approval") {
        return ErrorCategory::Held;
    }

    if err
        .chain()
        .any(|cause| cause.downcast_ref::<InputError>().is_some())
        || (msg.starts_with("agent run '") && msg.contains("' not found"))
    {
        return ErrorCategory::Input;
    }

    // An approved call that did not run is a tool failure, whatever its
    // message names.
    if msg.contains("did not complete when resumed") {
        return ErrorCategory::Tooling;
    }

    if msg.contains("api_key")
        || msg.contains("no provider could be auto-detected")
        || msg.contains("provider")
    {
        return ErrorCategory::Provider;
    }

    if msg.contains("--force")
        || msg.contains("destructive")
        || msg.contains("invalid value")
        || msg.contains("unknown argument")
        || msg.contains("failed to read input")
        || msg.contains("no prompt input")
        || msg.contains("input limit")
        || msg.contains("not valid utf-8")
        || msg.contains("prompt exceeds maximum length")
        || msg.contains("profile")
        || msg.contains("rag index")
        || msg.contains("embedder")
    {
        return ErrorCategory::Input;
    }

    if msg.contains("session") || msg.contains("sqlite") || msg.contains("migrate") {
        return ErrorCategory::Session;
    }

    if msg.contains("tool") || msg.contains("mcp") || msg.contains("retrieval") {
        return ErrorCategory::Tooling;
    }

    ErrorCategory::Internal
}

pub fn format_cli_error(err: &anyhow::Error, show_sensitive_config: bool) -> String {
    let category = categorize_error(err);
    let rendered_error = render_error_message(err, show_sensitive_config);
    format!(
        "[{}] {}\nHint: {}",
        category.code(),
        rendered_error,
        category.hint_for(err)
    )
}

pub fn render_error_message(err: &anyhow::Error, show_sensitive_config: bool) -> String {
    if show_sensitive_config {
        err.to_string()
    } else {
        redact_sensitive_text(&err.to_string())
    }
}

pub fn redact_sensitive_text(text: &str) -> String {
    redact_sqlite_urls(text)
}

pub fn redact_sqlite_urls(text: &str) -> String {
    const SQLITE_PREFIX: &str = "sqlite:";
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;

    while let Some(offset) = text[cursor..].find(SQLITE_PREFIX) {
        let start = cursor + offset;
        out.push_str(&text[cursor..start]);

        let remainder = &text[start..];
        let end = remainder
            .find(|ch: char| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
                    )
            })
            .unwrap_or(remainder.len());
        let token = &remainder[..end];
        out.push_str(&redact_sqlite_url_value(token));
        cursor = start + end;
    }

    out.push_str(&text[cursor..]);
    out
}

pub fn redact_sqlite_url_value(value: &str) -> String {
    if value.starts_with("sqlite://") {
        "sqlite://[REDACTED]".to_string()
    } else if value.starts_with("sqlite:") {
        "sqlite:[REDACTED]".to_string()
    } else {
        value.to_string()
    }
}
